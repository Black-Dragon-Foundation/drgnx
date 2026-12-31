//! The plugins' rows: install, approval by hash, a changed file, the lists per project, the rules, the store's quota and
//! the address decision. Each test is a pure one over a temp folder and a `runtime.db` in it (pattern D: no timing, no
//! second task), unless it says otherwise.

use super::io::{Denied, HttpPolicy, IoCtx, KvError, judge_http, kv_delete, kv_get, kv_put};
use super::*;
use crate::settings::overrides::Override;
use dromi::launch::NetCell;
use gleipnir::net::policy::{Class, HostAddrs};
use std::net::IpAddr;

struct Rig {
    dir: tempfile::TempDir,
    db: urdr::Handle,
    _store: urdr::Store,
    _decisions: urdr::Store,
    settings: Arc<Settings>,
    plugins: Plugins,
    /// The tree of the settings' owner of turns, which runs on the test's runtime.
    _owners: saman::tree::Tree,
}

impl Rig {
    fn root(&self) -> PathBuf {
        self.dir.path().join("data").join("plugins")
    }

    async fn put(&self, name: &str, manifest: &str, wasm: &[u8]) {
        let d = self.root().join(name);
        eitri::fs::create_dir_all_async(&d).await.unwrap();
        eitri::fs::write_async(d.join("plugin.json"), manifest.to_owned())
            .await
            .unwrap();
        eitri::fs::write_async(d.join("plugin.wasm"), wasm.to_vec())
            .await
            .unwrap();
    }

    async fn global(&self, name: &str, value: Value) {
        self.set(None, &[(name, value)]).await
    }

    /// The whole set of PROJECT (none: the global one).
    async fn set(&self, project: Option<&str>, list: &[(&str, Value)]) {
        let list = list
            .iter()
            .map(|(name, value)| Override {
                name: (*name).into(),
                value: value.clone(),
                source: "test".into(),
            })
            .collect();
        self.settings.set_overrides(project, list).await.unwrap();
    }
}

/// `runtime.db` and `decisions.db` in DIR, opened on a blocking thread: each store and its handle.
async fn open_dbs(dir: &Path) -> (urdr::Store, urdr::Handle, urdr::Store, urdr::Handle) {
    let at = dir.to_path_buf();
    crate::clock::blocking(move |b| {
        let (store, db) = crate::runtime_db::open(b, &at).unwrap();
        let (decisions, kept) = vitni::decisions_db::open(b, &at).unwrap();
        (store, db, decisions, kept)
    })
    .await
    .unwrap()
}

async fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let (store, db, decisions, kept) = open_dbs(dir.path()).await;
    let settings = Arc::new(Settings::new());
    settings.open(dir.path().to_path_buf(), db.clone());
    settings.keep_overrides(kept.clone());
    let owners = saman::tree::Tree::strict("plugins-test", saman::tree::Mode::Together);
    settings.start_turns(&owners);
    settings.refresh().await;
    let plugins = Plugins::default();
    let r = Rig {
        dir,
        db: db.clone(),
        _store: store,
        _decisions: decisions,
        settings: settings.clone(),
        plugins,
        _owners: owners,
    };
    r.plugins.open(r.root(), db, kept, settings);
    r
}

fn manifest(name: &str, extra: &str) -> String {
    format!(r#"{{"name":"{name}","version":"1.0.0"{extra}}}"#)
}

const ECHO: &str = r#","abilities":[{"name":"echo","description":"d","input_schema":{"type":"object"}}],"hosts":["api.example.com"]"#;

fn names(list: &[Arc<Plugin>]) -> Vec<&str> {
    list.iter().map(|p| p.manifest.name.as_str()).collect()
}

fn state(rows: &[PluginRow], name: &str) -> PluginState {
    rows.iter().find(|r| r.name == name).unwrap().state
}

fn hash_of(rows: &[PluginRow], name: &str) -> String {
    rows.iter()
        .find(|r| r.name == name)
        .and_then(|r| r.hash.as_ref())
        .unwrap()
        .as_str()
        .to_owned()
}

// [D] pure: plugins/install-then-list-unapproved
#[test]
fn install_then_list_unapproved() {
    saman::block_on_current(async move {
        let r = rig().await;
        let m = manifest("alpha", ECHO);
        r.put("alpha", &m, b"\0asm-one").await;
        let s = r.plugins.sync().await.unwrap();
        assert_eq!(s.rows.len(), 1);
        let row = &s.rows[0];
        assert_eq!(row.state, PluginState::Unapproved);
        assert_eq!(row.abilities, ["echo"]);
        assert_eq!(row.hosts, ["api.example.com:443"]);
        assert_eq!(
            hash_of(&s.rows, "alpha"),
            hex(&brokkr::plugin_hash(m.as_bytes(), b"\0asm-one"))
        );
        assert_eq!(
            s.changes,
            [Change {
                name: "alpha".into(),
                state: Some(PluginState::Unapproved)
            }]
        );
        // a second look finds nothing new, and nothing runs
        assert!(r.plugins.sync().await.unwrap().changes.is_empty());
        r.global(SETTING_PLUGINS, json!(["alpha"])).await;
        assert!(r.plugins.enabled_for(None).is_empty());
    })
}

/// The hub's start of the stores and the plugins over them, in DIR (the plugins' folder is `DIR/plugins`).
async fn start(dir: &Path) -> (urdr::Store, urdr::Store, urdr::Handle, Plugins) {
    let (runtime_store, db, kept_store, kept) = open_dbs(dir).await;
    let settings = Arc::new(Settings::new());
    settings.open(dir.to_path_buf(), db.clone());
    settings.keep_overrides(kept.clone());
    settings.refresh().await;
    let plugins = Plugins::default();
    plugins.open(dir.join("plugins"), db.clone(), kept, settings);
    (runtime_store, kept_store, db, plugins)
}

async fn install_alpha(dir: &Path) {
    let d = dir.join("plugins").join("alpha");
    eitri::fs::create_dir_all_async(&d).await.unwrap();
    eitri::fs::write_async(d.join("plugin.json"), manifest("alpha", ECHO))
        .await
        .unwrap();
    eitri::fs::write_async(d.join("plugin.wasm"), b"one")
        .await
        .unwrap();
}

// [D] pure: the approval is the user's decision, kept in decisions.db: an update that makes runtime.db again (it holds
// the hashes of the files on disk and the plugins' stores, and no decision) leaves a plugin approved, or disabled
#[test]
fn an_approval_and_a_disable_survive_a_rebuild_of_runtime_db() {
    urdr::schema::testing::as_the_update();
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        install_alpha(dir.path()).await;
        {
            let (runtime_store, kept_store, _, plugins) = start(dir.path()).await;
            let rows = plugins.sync().await.unwrap().rows;
            let (row, _) = plugins
                .approve("alpha", &hash_of(&rows, "alpha"))
                .await
                .unwrap();
            assert_eq!(row.state, PluginState::Approved);
            drop(plugins);
            vitni::decisions_db::end(runtime_store).await;
            vitni::decisions_db::end(kept_store).await;
        }
        let rebuild = || {
            let c = urdr::open_fixture(&dir.path().join("runtime.db")).unwrap();
            c.execute("update meta set value = '6' where key = 'schema'", [])
                .unwrap();
        };
        rebuild();
        {
            let (runtime_store, kept_store, _, plugins) = start(dir.path()).await;
            let rows = plugins.sync().await.unwrap().rows;
            assert_eq!(state(&rows, "alpha"), PluginState::Approved, "approved");
            let (row, _) = plugins.disable("alpha").await.unwrap();
            assert_eq!(row.state, PluginState::Disabled);
            drop(plugins);
            vitni::decisions_db::end(runtime_store).await;
            vitni::decisions_db::end(kept_store).await;
        }
        rebuild();
        let (_runtime_store, _kept_store, _, plugins) = start(dir.path()).await;
        let rows = plugins.sync().await.unwrap().rows;
        assert_eq!(state(&rows, "alpha"), PluginState::Disabled, "disabled");
    })
}

// [D] pure: the first start of a hub with decisions.db takes over the approvals runtime.db's `plugin` table kept: they
// move in one write and the table's columns are cleared. A later start takes nothing: the file has approvals by then.
#[test]
fn the_carry_over_moves_the_old_approvals_once() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        install_alpha(dir.path()).await;
        let (runtime_store, db, kept_store, kept) = open_dbs(dir.path()).await;
        let hash = hex(&brokkr::plugin_hash(
            manifest("alpha", ECHO).as_bytes(),
            b"one",
        ));
        let old = hash.clone();
        db.write(move |c| {
            c.execute(
                "insert into plugin(name, hash, approved_hash, approved_at, enabled, approved_reach) \
                 values ('alpha', ?1, ?1, 5.0, 1, '{\"abilities\":[\"echo\"],\"hooks\":[],\"hosts\":[]}')",
                [&old],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let settings = Arc::new(Settings::new());
        settings.open(dir.path().to_path_buf(), db.clone());
        settings.refresh().await;
        let plugins = Plugins::default();
        plugins.open(
            dir.path().join("plugins"),
            db.clone(),
            kept.clone(),
            settings.clone(),
        );
        let rows = plugins.sync().await.unwrap().rows;
        assert_eq!(state(&rows, "alpha"), PluginState::Approved, "taken over");
        let left: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "select count(*) from plugin where approved_hash is not null",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(left, 0, "moved, not copied");
        // the table's columns set again are not taken a second time
        let again = Plugins::default();
        again.open(dir.path().join("plugins"), db.clone(), kept, settings);
        db.write(move |c| {
            c.execute(
                "update plugin set approved_hash = 'bogus', enabled = 0 where name = 'alpha'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let rows = again.sync().await.unwrap().rows;
        assert_eq!(state(&rows, "alpha"), PluginState::Approved, "not again");
        vitni::decisions_db::end(runtime_store).await;
        vitni::decisions_db::end(kept_store).await;
    })
}

// [D] pure: plugins/approve-enables, and disable until approved again
#[test]
fn approve_enables_and_disable_switches_off() {
    saman::block_on_current(async move {
        let r = rig().await;
        r.put("alpha", &manifest("alpha", ECHO), b"one").await;
        r.global(SETTING_PLUGINS, json!(["alpha"])).await;
        let rows = r.plugins.sync().await.unwrap().rows;
        let (row, changes) = r
            .plugins
            .approve("alpha", &hash_of(&rows, "alpha"))
            .await
            .unwrap();
        assert_eq!(row.state, PluginState::Approved);
        assert_eq!(changes.len(), 1);
        assert_eq!(names(&r.plugins.enabled_for(None)), ["alpha"]);
        // approved, but not on the list: it does not run
        r.global(SETTING_PLUGINS, json!([])).await;
        assert!(r.plugins.enabled_for(None).is_empty());
        r.global(SETTING_PLUGINS, json!(["alpha"])).await;

        let (row, _) = r.plugins.disable("alpha").await.unwrap();
        assert_eq!(row.state, PluginState::Disabled);
        assert!(r.plugins.enabled_for(None).is_empty());
        let (row, _) = r
            .plugins
            .approve("alpha", &hash_of(&rows, "alpha"))
            .await
            .unwrap();
        assert_eq!(row.state, PluginState::Approved);
        assert_eq!(names(&r.plugins.enabled_for(None)), ["alpha"]);
    })
}

// [D] pure: plugins/a-changed-wasm-is-disabled-until-approved, and a-changed-plugin-lists-its-approved-reach
#[test]
fn a_changed_plugin_stops_and_lists_its_approved_reach() {
    saman::block_on_current(async move {
        let r = rig().await;
        r.put("alpha", &manifest("alpha", ECHO), b"one").await;
        r.global(SETTING_PLUGINS, json!(["alpha"])).await;
        let rows = r.plugins.sync().await.unwrap().rows;
        r.plugins
            .approve("alpha", &hash_of(&rows, "alpha"))
            .await
            .unwrap();
        assert_eq!(names(&r.plugins.enabled_for(None)), ["alpha"]);

        // the component is swapped, and the manifest asks for more
        let wider = r#","abilities":[{"name":"echo","description":"d","input_schema":{"type":"object"}},{"name":"more","description":"d","input_schema":{"type":"object"}}],"hosts":["api.example.com","evil.example.org"]"#;
        r.put("alpha", &manifest("alpha", wider), b"two").await;
        let s = r.plugins.sync().await.unwrap();
        let row = s.rows.iter().find(|x| x.name == "alpha").unwrap();
        assert_eq!(row.state, PluginState::Changed);
        assert!(
            r.plugins.enabled_for(None).is_empty(),
            "no call reaches the new code"
        );
        assert_eq!(row.abilities, ["echo", "more"]);
        assert_eq!(row.hosts, ["api.example.com:443", "evil.example.org:443"]);
        let was = row.approved_reach.clone().expect("the approved reach");
        assert_eq!(was.abilities, ["echo"]);
        assert_eq!(was.hosts, ["api.example.com:443"]);
        // the reach carries the store's size (the default here) for the page's diff
        assert_eq!(was.kv_bytes, Some(brokkr::manifest::MAX_KV_BYTES));
        assert_eq!(
            s.changes,
            [Change {
                name: "alpha".into(),
                state: Some(PluginState::Changed)
            }]
        );

        // approving what is shown now turns it on again, and the old reach is not kept in the row
        let (row, _) = r
            .plugins
            .approve("alpha", &hash_of(&s.rows, "alpha"))
            .await
            .unwrap();
        assert_eq!(row.state, PluginState::Approved);
        assert_eq!(row.approved_reach, None);
        assert_eq!(names(&r.plugins.enabled_for(None)), ["alpha"]);
    })
}

// [D] pure: plugins/approve-with-a-stale-hash-is-refused
#[test]
fn approve_with_a_stale_hash_is_refused() {
    saman::block_on_current(async move {
        let r = rig().await;
        r.put("alpha", &manifest("alpha", ""), b"one").await;
        let shown = hash_of(&r.plugins.sync().await.unwrap().rows, "alpha");
        r.put("alpha", &manifest("alpha", ""), b"two").await;
        let e = r.plugins.approve("alpha", &shown).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams);
        assert_eq!(e.path.as_deref(), Some("hash"));
        assert_eq!(
            state(&r.plugins.sync().await.unwrap().rows, "alpha"),
            PluginState::Unapproved
        );
        let e = r.plugins.approve("nope", &shown).await.unwrap_err();
        assert_eq!(e.path.as_deref(), Some("name"));
    })
}

// [D] pure: a folder that goes by another way keeps the plugin's data; `plugins remove` drops it
#[test]
fn only_a_remove_drops_the_kept_data() {
    saman::block_on_current(async move {
        let r = rig().await;
        r.put("alpha", &manifest("alpha", ""), b"x").await;
        r.plugins.sync().await.unwrap();
        super::io::kv_put(&r.db, "alpha", "k", b"v", 100)
            .await
            .unwrap();
        eitri::fs::remove_dir_all_async(r.root().join("alpha"))
            .await
            .unwrap();
        r.plugins.sync().await.unwrap();
        let kept = super::io::kv_get(&r.db, "alpha", "k").await.unwrap();
        assert_eq!(kept, Some(b"v".to_vec()));
        r.put("alpha", &manifest("alpha", ""), b"x").await;
        r.plugins.sync().await.unwrap();
        let root = r.root();
        crate::clock::blocking(move |b| remove(b, &root, "alpha"))
            .await
            .unwrap()
            .unwrap();
        r.plugins.sync().await.unwrap();
        let kept = super::io::kv_get(&r.db, "alpha", "k").await.unwrap();
        assert_eq!(kept, None);
    })
}

// [D] pure: a broken manifest is shown with its problem and cannot be approved; a removed folder is forgotten
#[test]
fn broken_and_removed_plugins() {
    saman::block_on_current(async move {
        let r = rig().await;
        r.put("good", &manifest("good", ""), b"x").await;
        r.put("bad", "{not json", b"x").await;
        let s = r.plugins.sync().await.unwrap();
        assert_eq!(state(&s.rows, "bad"), PluginState::Broken);
        assert!(
            s.rows
                .iter()
                .find(|x| x.name == "bad")
                .unwrap()
                .problem
                .is_some()
        );
        let e = r.plugins.approve("bad", &"0".repeat(64)).await.unwrap_err();
        assert_eq!(e.path.as_deref(), Some("name"));

        let h = hash_of(&s.rows, "good");
        r.plugins.approve("good", &h).await.unwrap();
        eitri::fs::remove_dir_all_async(r.root().join("good"))
            .await
            .unwrap();
        let s = r.plugins.sync().await.unwrap();
        assert!(s.changes.contains(&Change {
            name: "good".into(),
            state: None
        }));
        // its approval went with it: the same files back are unapproved again
        r.put("good", &manifest("good", ""), b"x").await;
        assert_eq!(
            state(&r.plugins.sync().await.unwrap().rows, "good"),
            PluginState::Unapproved
        );
    })
}

// [D] pure: plugins/project-override-disables
#[test]
fn a_project_list_replaces_the_global_one() {
    saman::block_on_current(async move {
        let r = rig().await;
        for n in ["alpha", "beta"] {
            r.put(n, &manifest(n, ""), n.as_bytes()).await;
        }
        let rows = r.plugins.sync().await.unwrap().rows;
        for n in ["alpha", "beta"] {
            r.plugins.approve(n, &hash_of(&rows, n)).await.unwrap();
        }
        r.global(SETTING_PLUGINS, json!(["beta", "alpha"])).await;
        r.set(Some("p"), &[(SETTING_PLUGINS, json!(["beta"]))])
            .await;
        assert_eq!(names(&r.plugins.enabled_for(None)), ["beta", "alpha"]);
        assert_eq!(names(&r.plugins.enabled_for(Some("p"))), ["beta"]);
        // a project that never sent a list has the global one
        assert_eq!(names(&r.plugins.enabled_for(Some("q"))), ["beta", "alpha"]);
        // a project's empty list is its own: nothing runs there
        r.set(Some("p"), &[(SETTING_PLUGINS, json!([]))]).await;
        assert!(r.plugins.enabled_for(Some("p")).is_empty());
    })
}

fn rule(id: Option<&str>, verdict: &str, reason: &str) -> Value {
    let mut r = json!({"point": "before-tool", "verdict": verdict, "reason": reason, "tool_kinds": ["execute"]});
    if let Some(id) = id {
        r["id"] = json!(id);
    }
    r
}

// [D] pure: rules_for_appends_and_switches_off_by_id
#[test]
fn rules_for_appends_and_switches_off_by_id() {
    saman::block_on_current(async move {
        let r = rig().await;
        let (a, b) = (
            rule(Some("a"), "deny", "no a"),
            rule(Some("b"), "annotate", "note b"),
        );
        r.global(SETTING_RULES, json!([a, b])).await;
        let ids = |rules: &[Rule]| -> Vec<Option<String>> {
            rules.iter().map(|x| x.id.clone()).collect()
        };
        assert_eq!(
            ids(&r.plugins.rules_for(None)),
            [Some("a".into()), Some("b".into())]
        );
        // the project switches `a` off and adds its own; the editor sends the merged list, so `b` comes again
        let mine = rule(None, "deny", "mine");
        r.set(
            Some("p"),
            &[
                (SETTING_RULES, json!([b, mine])),
                (SETTING_RULES_OFF, json!(["a"])),
            ],
        )
        .await;
        let got = r.plugins.rules_for(Some("p"));
        assert_eq!(ids(&got), [Some("b".into()), None]);
        assert_eq!(got[1].reason, "mine");
        // another project keeps the global rules, and the global ones are unchanged
        assert_eq!(r.plugins.rules_for(Some("q")).len(), 2);
        assert_eq!(r.plugins.rules_for(None).len(), 2);
        // keys may be written as the Lisp spells them
        r.set(
        Some("p"),
        &[(
            SETTING_RULES,
            json!([{"point": "after-edit", "tool-kinds": ["edit"], "verdict": "annotate", "reason": "x"}]),
        )],
    )
    .await;
        assert_eq!(r.plugins.rules_for(Some("p")).len(), 3);
    })
}

// [D] pure: settings/a-bad-project-rule-is-refused-with-its-path
#[test]
fn a_bad_project_rule_refuses_the_whole_set_with_its_path() {
    saman::block_on_current(async move {
        let r = rig().await;
        let good = Override {
            name: SETTING_PLUGINS.into(),
            value: json!(["alpha"]),
            source: "test".into(),
        };
        let bad = Override {
            name: SETTING_RULES.into(),
            value: json!([rule(None, "deny", "ok"), rule(None, "wild", "no")]),
            source: "test".into(),
        };
        let e = r
            .settings
            .set_overrides(Some("p"), vec![good, bad])
            .await
            .unwrap_err();
        assert_eq!(
            e.path.as_deref(),
            Some("overrides[1].value[1].verdict"),
            "{e:?}"
        );
        // nothing was kept, not even the good entry
        assert!(r.settings.project_value(SETTING_PLUGINS, "p").is_none());
        // a bad id too
        let bad = Override {
            name: SETTING_RULES.into(),
            value: json!([rule(Some("Bad Id"), "deny", "no")]),
            source: "test".into(),
        };
        let e = r
            .settings
            .set_overrides(Some("p"), vec![bad])
            .await
            .unwrap_err();
        assert_eq!(e.path.as_deref(), Some("overrides[0].value[0].id"), "{e:?}");
    })
}

// [D] pure: kv_quota_enforced
#[test]
fn kv_quota_enforced() {
    saman::block_on_current(async move {
        let r = rig().await;
        let db = &r.db;
        kv_put(db, "alpha", "k1", b"12345678", 16).await.unwrap(); // 2 + 8
        assert_eq!(
            kv_put(db, "alpha", "k2", b"123456789", 16).await, // 2 + 9 more: over
            Err(KvError::Quota { limit: 16 })
        );
        assert_eq!(kv_get(db, "alpha", "k2").await, Ok(None));
        // replacing a value is counted by its new size, not added to the old
        kv_put(db, "alpha", "k1", b"123456789012", 16)
            .await
            .unwrap();
        assert_eq!(
            kv_get(db, "alpha", "k1").await,
            Ok(Some(b"123456789012".to_vec()))
        );
        assert_eq!(
            kv_put(db, "alpha", "k1", b"1234567890123456", 16).await,
            Err(KvError::Quota { limit: 16 })
        );
        // the store is the plugin's own
        kv_put(db, "beta", "k1", b"12345678901234", 16)
            .await
            .unwrap();
        kv_delete(db, "alpha", "k1").await.unwrap();
        kv_put(db, "alpha", "k2", b"1234567890", 16).await.unwrap();
    })
}

fn public(name: &str) -> Vec<IpAddr> {
    let _only_when_used_elsewhere = &name;
    vec!["93.184.216.34".parse().unwrap()]
}

fn policy<'a>(
    ctx: Option<(&'a IoCtx, NetCell)>,
    hosts: &'a [String],
    tier: &'a [String],
    pins: &'a [(String, IpAddr)],
    own: &'a HostAddrs,
) -> HttpPolicy<'a> {
    HttpPolicy {
        ctx,
        manifest_hosts: hosts,
        plugin_tier: tier,
        pins,
        host_addrs: own,
    }
}

// [D] pure: http_refused_for_a_host_off_the_plugin_tier
#[test]
fn http_refused_for_a_host_off_the_plugin_tier() {
    let (sid, own) = (IoCtx::Session("s1".into()), HostAddrs::default());
    let hosts = [
        "api.example.com:443".to_string(),
        "other.example.com:443".to_string(),
    ];
    let tier = ["api.example.com:443".to_string()];
    for cell in [NetCell::ProviderOnly, NetCell::ProviderAndPackages] {
        let p = policy(Some((&sid, cell)), &hosts, &tier, &[], &own);
        let ok = judge_http("api.example.com:443", &p, &public).unwrap();
        assert_eq!(ok[0].port(), 443);
        // the manifest names it, the tier does not
        assert_eq!(
            judge_http("other.example.com:443", &p, &public),
            Err(Denied::NotOnTier)
        );
        // the tier would, the manifest does not
        let t2 = [
            "api.example.com:443".to_string(),
            "free.example.com:443".to_string(),
        ];
        let p = policy(Some((&sid, cell)), &hosts, &t2, &[], &own);
        assert_eq!(
            judge_http("free.example.com:443", &p, &public),
            Err(Denied::NotInManifest)
        );
    }
    // in `open` a manifest host needs no tier
    let p = policy(Some((&sid, NetCell::Open)), &hosts, &[], &[], &own);
    assert!(judge_http("other.example.com:443", &p, &public).is_ok());
}

// [D] pure: open_cell_still_refuses_loopback (a stub resolver maps a public-looking name to 127.0.0.1)
#[test]
fn open_cell_still_refuses_loopback() {
    let (sid, own) = (IoCtx::Session("s1".into()), HostAddrs::default());
    let hosts = [
        "looks-public.example.com:443".to_string(),
        "localhost:9222".to_string(),
        "metadata.example.com:443".to_string(),
        "lan.example.com:443".to_string(),
        "metadata.google.internal:443".to_string(),
        "host.drgnx.internal:8080".to_string(),
    ];
    let p = policy(Some((&sid, NetCell::Open)), &hosts, &[], &[], &own);
    let resolve = |n: &str| -> Vec<IpAddr> {
        match n {
            "looks-public.example.com" | "localhost" => vec!["127.0.0.1".parse().unwrap()],
            "metadata.example.com" => vec!["169.254.169.254".parse().unwrap()],
            "lan.example.com" => vec!["192.168.1.5".parse().unwrap()],
            _ => public(n),
        }
    };
    let class = |r: Result<_, Denied>| match r {
        Err(Denied::Address(_, c)) => Some(c),
        _ => None,
    };
    assert_eq!(
        class(judge_http("looks-public.example.com:443", &p, &resolve)),
        Some(Class::Loopback)
    );
    assert_eq!(
        class(judge_http("localhost:9222", &p, &resolve)),
        Some(Class::Loopback)
    );
    assert_eq!(
        class(judge_http("metadata.example.com:443", &p, &resolve)),
        Some(Class::Never)
    );
    // a LAN address is refused for a name nobody pinned
    assert_eq!(
        class(judge_http("lan.example.com:443", &p, &resolve)),
        Some(Class::Lan)
    );
    // names the policy refuses by name, whatever they resolve to
    assert!(matches!(
        judge_http("metadata.google.internal:443", &p, &resolve),
        Err(Denied::Target(_))
    ));
    assert!(matches!(
        judge_http("host.drgnx.internal:8080", &p, &resolve),
        Err(Denied::Target(_))
    ));
    // one bad address among good ones refuses the name
    let mixed = |_: &str| -> Vec<IpAddr> {
        vec![
            "93.184.216.34".parse().unwrap(),
            "10.0.0.1".parse().unwrap(),
        ]
    };
    assert!(judge_http("lan.example.com:443", &p, &mixed).is_err());
    // a name the user pinned may reach the LAN, never loopback
    let pins = [
        (
            "lan.example.com".to_string(),
            "192.168.1.5".parse::<IpAddr>().unwrap(),
        ),
        (
            "looks-public.example.com".to_string(),
            "127.0.0.1".parse::<IpAddr>().unwrap(),
        ),
    ];
    let p = policy(Some((&sid, NetCell::Open)), &hosts, &[], &pins, &own);
    assert_eq!(
        judge_http("lan.example.com:443", &p, &resolve).unwrap()[0]
            .ip()
            .to_string(),
        "192.168.1.5"
    );
    assert_eq!(
        class(judge_http("looks-public.example.com:443", &p, &resolve)),
        Some(Class::Loopback)
    );
    // an IP literal is no host name
    let lit = ["10.0.0.1:443".to_string()];
    let p = policy(Some((&sid, NetCell::Open)), &lit, &[], &[], &own);
    assert!(matches!(
        judge_http("10.0.0.1:443", &p, &resolve),
        Err(Denied::Target(_))
    ));
}

// [D] pure: http_with_no_session_and_no_job_is_refused
#[test]
fn http_with_no_session_and_no_job_is_refused() {
    let own = HostAddrs::default();
    let hosts = ["api.example.com:443".to_string()];
    let p = policy(None, &hosts, &hosts, &[], &own);
    assert_eq!(
        judge_http("api.example.com:443", &p, &public),
        Err(Denied::NoContext)
    );
    let job = IoCtx::Job("j1".into());
    let p = policy(
        Some((&job, NetCell::ProviderOnly)),
        &hosts,
        &hosts,
        &[],
        &own,
    );
    assert!(judge_http("api.example.com:443", &p, &public).is_ok());
}

fn source(b: &saman::Blocking, dir: &Path, manifest: &str, wasm: &[u8]) -> PathBuf {
    let s = dir.join("src");
    eitri::fs::create_dir_all(b, &s).unwrap();
    eitri::fs::write(b, s.join("plugin.json"), manifest).unwrap();
    eitri::fs::write(b, s.join("plugin.wasm"), wasm).unwrap();
    s
}

/// [`install`] from an async test, on a blocking thread.
async fn installed(root: &Path, src: &Path, replace: bool) -> villa::Result<Installation> {
    let (root, src) = (root.to_owned(), src.to_owned());
    crate::clock::blocking(move |b| install(b, &root, &src, replace))
        .await
        .unwrap()
}

// [D] pure: install copies, refuses a name that is there, and replaces with the flag; an approved plugin turns changed
#[test]
fn install_copies_refuses_an_existing_name_and_replaces_with_a_flag() {
    saman::block_on_current(async move {
        use std::os::unix::fs::PermissionsExt;
        let r = rig().await;
        let m = manifest("alpha", ECHO);
        let (at, text) = (r.dir.path().to_owned(), m.clone());
        let src = crate::clock::blocking(move |b| source(b, &at, &text, b"one"))
            .await
            .unwrap();
        let got = installed(&r.root(), &src, false).await.unwrap();
        assert_eq!(got.name, "alpha");
        assert_eq!(got.version, "1.0.0");
        assert_eq!(got.hash, hex(&brokkr::plugin_hash(m.as_bytes(), b"one")));
        let dest = r.root().join("alpha");
        assert_eq!(
            eitri::fs::read_async(dest.join("plugin.wasm"))
                .await
                .unwrap(),
            b"one"
        );
        assert_eq!(
            eitri::fs::metadata_async(&dest)
                .await
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            eitri::fs::metadata_async(r.root())
                .await
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        let rows = r.plugins.sync().await.unwrap().rows;
        assert_eq!(hash_of(&rows, "alpha"), got.hash);
        r.plugins.approve("alpha", &got.hash).await.unwrap();

        eitri::fs::write_async(src.join("plugin.wasm"), b"two")
            .await
            .unwrap();
        let e = installed(&r.root(), &src, false).await.unwrap_err();
        assert!(e.message().contains("--replace"), "{e}");
        assert_eq!(
            eitri::fs::read_async(dest.join("plugin.wasm"))
                .await
                .unwrap(),
            b"one",
            "nothing changed"
        );
        let again = installed(&r.root(), &src, true).await.unwrap();
        assert_ne!(again.hash, got.hash);
        assert_eq!(
            eitri::fs::read_async(dest.join("plugin.wasm"))
                .await
                .unwrap(),
            b"two"
        );
        assert_eq!(
            state(&r.plugins.sync().await.unwrap().rows, "alpha"),
            PluginState::Changed
        );
        // no staging folder is left beside the plugins
        let left: Vec<_> = eitri::fs::read_dir_async(r.dir.path().join("data"))
            .await
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["plugins"]);
    })
}

// [D] pure: a manifest that does not read, a missing component and a link copy nothing
#[test]
fn install_refuses_what_does_not_read() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data").join("plugins");
        let src = source(b, dir.path(), "{not json", b"x");
        assert!(
            install(b, &root, &src, false)
                .unwrap_err()
                .message()
                .contains("plugin.json")
        );
        eitri::fs::write(b, src.join("plugin.json"), manifest("alpha", "")).unwrap();
        eitri::fs::remove_file(b, src.join("plugin.wasm")).unwrap();
        assert!(
            install(b, &root, &src, false)
                .unwrap_err()
                .message()
                .contains("plugin.wasm")
        );
        eitri::fs::write(b, dir.path().join("elsewhere"), b"x").unwrap();
        eitri::fs::symlink(b, dir.path().join("elsewhere"), src.join("plugin.wasm")).unwrap();
        assert!(
            install(b, &root, &src, false).is_err(),
            "a link is never followed"
        );
        assert!(!eitri::fs::present(b, root.join("alpha")));
        assert!(install(b, &root, &dir.path().join("none"), false).is_err());
    })
    .unwrap();
}

// [D] pure: a replace that cannot be made leaves the plugin that was there; one that is made takes its place
#[test]
fn a_replace_that_fails_keeps_the_old_plugin() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (stage, dest) = (dir.path().join("stage"), dir.path().join("alpha"));
        eitri::fs::create_dir(b, &dest).unwrap();
        eitri::fs::write(b, dest.join("plugin.wasm"), b"old").unwrap();
        // the new files are not there
        assert!(put_in_place(b, &stage, &dest).is_err());
        assert_eq!(
            eitri::fs::read(b, dest.join("plugin.wasm")).unwrap(),
            b"old"
        );
        eitri::fs::create_dir(b, &stage).unwrap();
        eitri::fs::write(b, stage.join("plugin.wasm"), b"new").unwrap();
        put_in_place(b, &stage, &dest).unwrap();
        assert_eq!(
            eitri::fs::read(b, dest.join("plugin.wasm")).unwrap(),
            b"new"
        );
        assert_eq!(
            eitri::fs::read(b, stage.join("plugin.wasm")).unwrap(),
            b"old"
        );
    })
    .unwrap();
}

// [D] pure: remove deletes the folder; a name that is no plugin's is refused
#[test]
fn remove_deletes_the_folder() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let src = source(b, dir.path(), &manifest("alpha", ""), b"x");
        install(b, &root, &src, false).unwrap();
        assert!(remove(b, &root, "../alpha").is_err());
        assert!(remove(b, &root, "beta").is_err());
        remove(b, &root, "alpha").unwrap();
        assert!(!eitri::fs::present(b, root.join("alpha")));
    })
    .unwrap();
}
